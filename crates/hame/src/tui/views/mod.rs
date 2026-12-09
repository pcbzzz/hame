//! The bottom pane's views: a stack over the composer, each a renderable that takes keys.
//! Feature behavior lives in the model and the action handler, never here as a new method.

pub mod composer;
pub mod form;
pub mod menu;
pub mod pager;
pub mod popup;
mod prompt;

use ratatui::crossterm::event::KeyEvent;

use super::action::Action;
use super::keymap::Keymap;
use super::render::Renderable;

/// What a view did with a key.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Not for this view; the view below gets it.
    Ignored,
    Handled(Option<Action>),
    /// The view is finished and leaves the stack.
    Done(Option<Action>),
}

pub trait View: Renderable {
    fn key(&mut self, key: KeyEvent, keymap: &Keymap) -> Outcome;

    fn paste(&mut self, _text: &str) -> Outcome {
        Outcome::Ignored
    }

    /// Whether it takes the whole screen rather than sitting above the composer.
    fn fullscreen(&self) -> bool {
        false
    }
}
