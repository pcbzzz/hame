//! A list to choose from, built from data: the session picker, permission prompts and
//! questions are all menus. Items can be filtered by typing, picked several at a time, and
//! followed by a row for typing an answer of one's own.

use std::collections::BTreeSet;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{Outcome, View};
use crate::tui::action::Action;
use crate::tui::keymap::{Bound, Context, Keymap};
use crate::tui::render::{Lines, Renderable, theme};

/// Most rows shown at once; the list scrolls past them.
const ROWS: usize = 10;

pub struct Item {
    label: String,
    detail: Option<String>,
    shortcut: Option<char>,
    action: Action,
}

impl Item {
    pub fn new(label: impl Into<String>, action: Action) -> Self {
        Self {
            label: label.into(),
            detail: None,
            shortcut: None,
            action,
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into()).filter(|d| !d.is_empty());
        self
    }

    pub fn shortcut(mut self, key: char) -> Self {
        self.shortcut = Some(key);
        self
    }
}

/// The row for typing an answer of one's own.
struct Own {
    placeholder: String,
    text: String,
    action: Box<dyn Fn(String) -> Action>,
}

#[derive(Default)]
pub struct Menu {
    title: Option<String>,
    body: Vec<String>,
    items: Vec<Item>,
    /// With `Some`, typing filters the items.
    filter: Option<String>,
    /// For a menu where several items can be picked: builds the action from their labels.
    multi: Option<Box<dyn Fn(Vec<String>) -> Action>>,
    picked: BTreeSet<usize>,
    own: Option<Own>,
    on_close: Option<Action>,
    /// The highlighted row of those shown: an item, or the own row after them.
    selected: usize,
}

impl Menu {
    pub fn new(items: Vec<Item>) -> Self {
        Self {
            items,
            ..Self::default()
        }
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Text under the title, e.g. the command a permission prompt is about.
    pub fn body(mut self, body: &str) -> Self {
        self.body.extend(body.lines().map(str::to_string));
        self
    }

    pub fn filterable(mut self) -> Self {
        self.filter = Some(String::new());
        self
    }

    /// Lets several items be picked; `action` gets their labels, then the own row's text.
    pub fn multi(mut self, action: impl Fn(Vec<String>) -> Action + 'static) -> Self {
        self.multi = Some(Box::new(action));
        self
    }

    /// Adds the row for typing an answer of one's own.
    pub fn own(
        mut self,
        placeholder: impl Into<String>,
        action: impl Fn(String) -> Action + 'static,
    ) -> Self {
        self.own = Some(Own {
            placeholder: placeholder.into(),
            text: String::new(),
            action: Box::new(action),
        });
        self
    }

    /// What Esc does besides closing the menu.
    pub fn on_close(mut self, action: Action) -> Self {
        self.on_close = Some(action);
        self
    }

    /// The items shown, by index: all of them, or those matching the filter, exact matches
    /// first, then prefixes, then other substrings.
    fn shown(&self) -> Vec<usize> {
        let Some(filter) = self.filter.as_deref().filter(|f| !f.is_empty()) else {
            return (0..self.items.len()).collect();
        };
        let filter = filter.to_lowercase();
        let mut ranked: Vec<(u8, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let label = item.label.to_lowercase();
                let rank = match () {
                    _ if label == filter => 0,
                    _ if label.starts_with(&filter) => 1,
                    _ if label.contains(&filter) => 2,
                    _ => return None,
                };
                Some((rank, i))
            })
            .collect();
        ranked.sort();

        ranked.into_iter().map(|(_, i)| i).collect()
    }

    fn on_own_row(&self, shown: usize) -> bool {
        self.own.is_some() && self.selected == shown
    }

    /// The action for choosing the highlighted row, if it can be chosen.
    fn choose(&self, shown: &[usize]) -> Option<Action> {
        let own = self
            .own
            .as_ref()
            .map(|own| own.text.trim().to_string())
            .filter(|text| !text.is_empty());

        if let Some(multi) = &self.multi {
            let mut labels: Vec<String> = self
                .picked
                .iter()
                .map(|&i| self.items[i].label.clone())
                .collect();
            labels.extend(own);
            return (!labels.is_empty()).then(|| multi(labels));
        }
        match shown.get(self.selected) {
            Some(&i) => Some(self.items[i].action.clone()),
            None => Some((self.own.as_ref()?.action)(own?)),
        }
    }

    /// The text typing goes to now, if any.
    fn typing(&mut self, shown: usize) -> Option<&mut String> {
        if self.on_own_row(shown) {
            return self.own.as_mut().map(|own| &mut own.text);
        }

        self.filter.as_mut()
    }

    /// The menu as lines, and the row and column of the text cursor, if one is shown.
    fn lines(&self) -> (Vec<Line<'_>>, Option<(u16, u16)>) {
        let shown = self.shown();
        let mut lines = Vec::new();
        let mut cursor = None;

        if let Some(title) = &self.title {
            lines.push(Line::styled(format!("  {title}"), theme::BOLD));
        }
        lines.extend(
            self.body
                .iter()
                .map(|line| Line::styled(format!("  {line}"), theme::DIM)),
        );
        if let Some(filter) = &self.filter {
            cursor = Some((lines.len() as u16, 4 + filter.width() as u16));
            lines.push(Line::from(vec![
                Span::styled("  › ", theme::DIM),
                Span::raw(filter.as_str()),
            ]));
        }

        let rows = shown.len() + usize::from(self.own.is_some());
        let first = self
            .selected
            .saturating_sub(ROWS - 1)
            .min(rows.saturating_sub(ROWS));
        for row in first..rows.min(first + ROWS) {
            let selected = row == self.selected;
            let lead = if selected { "› " } else { "  " };
            let number = format!("{}. ", row + 1);
            let line = match shown.get(row) {
                Some(&i) => self.item_line(i, selected),
                None => {
                    let own = self.own.as_ref().expect("the last row is the own row");
                    let text = match own.text.is_empty() {
                        true => Span::styled(own.placeholder.as_str(), theme::DIM),
                        false => Span::raw(own.text.as_str()),
                    };
                    if selected {
                        let col = lead.width() + number.width() + own.text.width();
                        cursor = Some((lines.len() as u16, col as u16));
                    }
                    vec![text]
                }
            };
            let mut spans = vec![Span::raw(lead), Span::raw(number)];
            spans.extend(line);
            lines.push(Line::from(spans));
        }
        if shown.is_empty() && self.own.is_none() {
            lines.push(Line::styled("  No matches", theme::DIM));
        }

        (lines, cursor)
    }

    fn item_line(&self, index: usize, selected: bool) -> Vec<Span<'_>> {
        let item = &self.items[index];
        let mark = match (self.multi.is_some(), self.picked.contains(&index)) {
            (true, true) => "[x] ",
            (true, false) => "[ ] ",
            (false, _) => "",
        };
        let style = if selected {
            theme::BOLD
        } else {
            Default::default()
        };
        let mut spans = vec![Span::styled(format!("{mark}{}", item.label), style)];
        if let Some(key) = item.shortcut {
            spans.push(Span::styled(format!(" ({key})"), theme::DIM));
        }
        if let Some(detail) = &item.detail {
            spans.push(Span::styled(format!("  {detail}"), theme::DIM));
        }

        spans
    }
}

impl View for Menu {
    fn key(&mut self, key: KeyEvent, keymap: &Keymap) -> Outcome {
        let shown = self.shown();
        let rows = shown.len() + usize::from(self.own.is_some());

        match keymap.lookup(Context::Menu, key, false) {
            Some(Bound::Up) => self.selected = self.selected.saturating_sub(1),
            Some(Bound::Down) => self.selected = (self.selected + 1).min(rows.saturating_sub(1)),
            Some(Bound::Toggle) if self.multi.is_some() && self.selected < shown.len() => {
                let item = shown[self.selected];
                if !self.picked.remove(&item) {
                    self.picked.insert(item);
                }
            }
            Some(Bound::Pick) => {
                return match self.choose(&shown) {
                    Some(action) => Outcome::Done(Some(action)),
                    None => Outcome::Handled(None),
                };
            }
            Some(Bound::Close) => return Outcome::Done(self.on_close.clone()),
            _ => return self.typed(key, &shown),
        }

        Outcome::Handled(None)
    }

    fn paste(&mut self, text: &str) -> Outcome {
        let shown = self.shown().len();
        match self.typing(shown) {
            Some(typing) => {
                typing.push_str(&text.replace(['\r', '\n'], " "));
                Outcome::Handled(None)
            }
            None => Outcome::Ignored,
        }
    }
}

impl Menu {
    /// A key that isn't a menu binding: text for the filter or the own row, or a shortcut.
    fn typed(&mut self, key: KeyEvent, shown: &[usize]) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let filtering = self.filter.is_some();

        if let Some(typing) = self.typing(shown.len()) {
            match key.code {
                KeyCode::Char(c) if plain => typing.push(c),
                KeyCode::Backspace => {
                    typing.pop();
                }
                _ => return Outcome::Ignored,
            }
            if filtering {
                self.selected = 0;
            }
            return Outcome::Handled(None);
        }

        let KeyCode::Char(c) = key.code else {
            return Outcome::Ignored;
        };
        let by_shortcut = self.items.iter().position(|item| item.shortcut == Some(c));
        let by_number = c
            .to_digit(10)
            .and_then(|n| shown.get((n as usize).checked_sub(1)?).copied());
        match by_shortcut.or(by_number) {
            Some(i) if self.multi.is_none() => Outcome::Done(Some(self.items[i].action.clone())),
            _ => Outcome::Handled(None),
        }
    }
}

impl Renderable for Menu {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        Lines(self.lines().0).render(area, buf);
    }

    fn height(&self, width: u16) -> u16 {
        Lines(self.lines().0).height(width)
    }

    fn cursor(&self, area: Rect) -> Option<Position> {
        let (row, col) = self.lines().1?;

        Some(Position {
            x: area.x + col.min(area.width.saturating_sub(1)),
            y: area.y + row.min(area.height.saturating_sub(1)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(menu: &mut Menu, text: &str) {
        for c in text.chars() {
            menu.key(key(KeyCode::Char(c)), &Keymap);
        }
    }

    #[test]
    fn filtering_puts_exact_then_prefix_then_substring_matches_first() {
        let item = |label: &str| Item::new(label, Action::Restore(label.into()));
        let mut menu = Menu::new(vec![item("unmodel"), item("models"), item("model")]).filterable();

        typed(&mut menu, "model");
        let order: Vec<&str> = menu
            .shown()
            .iter()
            .map(|&i| menu.items[i].label.as_str())
            .collect();

        assert_eq!(order, ["model", "models", "unmodel"]);
    }

    #[test]
    fn typing_on_the_own_row_writes_the_answer_instead_of_firing_shortcuts() {
        let mut menu = Menu::new(vec![Item::new("Yes", Action::Quit).shortcut('y')])
            .own("Tell the agent…", Action::Restore);

        menu.key(key(KeyCode::Down), &Keymap);
        typed(&mut menu, "yes but");
        let outcome = menu.key(key(KeyCode::Enter), &Keymap);

        assert_eq!(
            outcome,
            Outcome::Done(Some(Action::Restore("yes but".into())))
        );
    }
}
