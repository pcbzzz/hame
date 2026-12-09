//! Windows sends pastes as key events, and Shift+Enter in some terminals as the characters of
//! `ESC [ 1 3 ; 2 u`. Plain keys are held until a gap: keys under [`GAP`] apart came from a
//! paste (Codex's measured threshold), unless they spell Shift+Enter.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Keys closer together than this weren't typed by hand.
pub const GAP: Duration = Duration::from_millis(8);

/// Shift+Enter, as the kitty keyboard protocol writes it.
const SHIFT_ENTER: &[KeyCode] = &[
    KeyCode::Esc,
    KeyCode::Char('['),
    KeyCode::Char('1'),
    KeyCode::Char('3'),
    KeyCode::Char(';'),
    KeyCode::Char('2'),
    KeyCode::Char('u'),
];

#[derive(Debug, PartialEq)]
pub enum Input {
    Key(KeyEvent),
    Paste(String),
    NewLine,
}

#[derive(Debug, Default)]
pub struct Burst {
    held: Vec<KeyEvent>,
    last: Option<Instant>,
}

impl Burst {
    /// Whether keys are held, so [`Burst::flush`] is wanted once [`GAP`] has passed.
    pub fn holding(&self) -> bool {
        !self.held.is_empty()
    }

    /// Takes a key; returns what's ready.
    pub fn push(&mut self, key: KeyEvent, now: Instant) -> Vec<Input> {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let holdable =
            plain && matches!(key.code, KeyCode::Char(_) | KeyCode::Enter | KeyCode::Esc);
        let close = self.last.is_some_and(|last| now.duration_since(last) < GAP);
        if !holdable {
            let mut ready = self.take();
            ready.push(Input::Key(key));
            return ready;
        }

        let mut ready = if close { Vec::new() } else { self.take() };
        self.held.push(key);
        self.last = Some(now);
        let codes: Vec<KeyCode> = self.held.iter().map(|k| k.code).collect();
        if codes == SHIFT_ENTER {
            self.held.clear();
            ready.push(Input::NewLine);
        }

        ready
    }

    /// Releases held keys once [`GAP`] has passed since the last.
    pub fn flush(&mut self, now: Instant) -> Vec<Input> {
        match self.last {
            Some(last) if now.duration_since(last) >= GAP => self.take(),
            _ => Vec::new(),
        }
    }

    /// The held keys: one as itself, a paste's as text, an unfinished escape sequence as
    /// the keys it was.
    fn take(&mut self) -> Vec<Input> {
        let held = std::mem::take(&mut self.held);
        let escape = held.first().is_some_and(|k| k.code == KeyCode::Esc);
        if held.len() <= 1 || escape {
            return held.into_iter().map(Input::Key).collect();
        }

        let text = held
            .iter()
            .filter_map(|key| match key.code {
                KeyCode::Char(c) => Some(c),
                KeyCode::Enter => Some('\n'),
                _ => None,
            })
            .collect();
        vec![Input::Paste(text)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn feed(burst: &mut Burst, codes: &[KeyCode], start: Instant, apart: Duration) -> Vec<Input> {
        let mut ready = Vec::new();
        for (i, code) in codes.iter().enumerate() {
            ready.extend(burst.push(key(*code), start + apart * i as u32));
        }
        ready.extend(burst.flush(start + apart * codes.len() as u32 + GAP));

        ready
    }

    #[test]
    fn a_pasted_enter_becomes_a_new_line_instead_of_sending() {
        let mut burst = Burst::default();
        let codes = [KeyCode::Char('a'), KeyCode::Enter, KeyCode::Char('b')];

        let ready = feed(&mut burst, &codes, Instant::now(), Duration::from_millis(1));

        assert_eq!(ready, [Input::Paste("a\nb".into())]);
    }

    #[test]
    fn typed_keys_stay_keys() {
        let mut burst = Burst::default();
        let codes = [KeyCode::Char('h'), KeyCode::Enter];

        let ready = feed(
            &mut burst,
            &codes,
            Instant::now(),
            Duration::from_millis(40),
        );

        assert_eq!(
            ready,
            [Input::Key(key(codes[0])), Input::Key(key(codes[1]))]
        );
    }

    #[test]
    fn shift_enter_spelled_as_an_escape_sequence_adds_a_new_line() {
        let mut burst = Burst::default();

        let ready = feed(
            &mut burst,
            SHIFT_ENTER,
            Instant::now(),
            Duration::from_millis(1),
        );

        assert_eq!(ready, [Input::NewLine]);
    }

    #[test]
    fn esc_pressed_alone_still_arrives() {
        let mut burst = Burst::default();

        let ready = feed(&mut burst, &[KeyCode::Esc], Instant::now(), Duration::ZERO);

        assert_eq!(ready, [Input::Key(key(KeyCode::Esc))]);
    }
}
