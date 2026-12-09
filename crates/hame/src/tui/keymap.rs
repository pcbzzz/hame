//! Which key does what where. Views look keys up here, and the help screen and footer hints
//! are generated from the same table, so they can't drift from the real bindings.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Where a key is pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Context {
    Composer,
    /// The `/` or `@` list above the composer.
    Popup,
    Menu,
    Pager,
}

impl Context {
    fn title(self) -> &'static str {
        match self {
            Context::Composer => "Composer",
            Context::Popup => "Completion lists",
            Context::Menu => "Menus and prompts",
            Context::Pager => "Full-screen views",
        }
    }
}

/// What a bound key means in its context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    Send,
    Queue,
    SendNow,
    NewLine,
    Interrupt,
    Clear,
    TakeBack,
    Help,
    Expand,
    ExpandTasks,
    CycleMode,
    Editor,
    PasteImage,
    SearchHistory,
    Complete,
    PageUp,
    PageDown,
    Up,
    Down,
    Toggle,
    Pick,
    Close,
}

struct Binding {
    context: Context,
    bound: Bound,
    keys: &'static [(KeyCode, KeyModifiers)],
    /// The keys as shown, e.g. `shift+enter`.
    label: &'static str,
    description: &'static str,
    /// Only on an empty composer; otherwise the key edits the text.
    when_empty: bool,
}

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
const ALT: KeyModifiers = KeyModifiers::ALT;

const fn bind(
    context: Context,
    bound: Bound,
    keys: &'static [(KeyCode, KeyModifiers)],
    label: &'static str,
    description: &'static str,
) -> Binding {
    Binding {
        context,
        bound,
        keys,
        label,
        description,
        when_empty: false,
    }
}

const fn on_empty(binding: Binding) -> Binding {
    Binding {
        when_empty: true,
        ..binding
    }
}

const BINDINGS: &[Binding] = &[
    bind(
        Context::Composer,
        Bound::Send,
        &[(KeyCode::Enter, NONE)],
        "enter",
        "Send; while the agent works, steer it",
    ),
    bind(
        Context::Composer,
        Bound::Queue,
        &[(KeyCode::Tab, NONE)],
        "tab",
        "Queue for after the agent's turn",
    ),
    bind(
        Context::Composer,
        Bound::SendNow,
        &[(KeyCode::Enter, CTRL)],
        "ctrl+enter",
        "Interrupt and send now",
    ),
    bind(
        Context::Composer,
        Bound::NewLine,
        &[
            (KeyCode::Enter, SHIFT),
            (KeyCode::Char('j'), CTRL),
            (KeyCode::Enter, ALT),
        ],
        "shift+enter, ctrl+j",
        "New line",
    ),
    bind(
        Context::Composer,
        Bound::Interrupt,
        &[(KeyCode::Esc, NONE)],
        "esc",
        "Interrupt the agent",
    ),
    bind(
        Context::Composer,
        Bound::Clear,
        &[(KeyCode::Char('c'), CTRL)],
        "ctrl+c",
        "Clear; twice quits",
    ),
    on_empty(bind(
        Context::Composer,
        Bound::TakeBack,
        &[(KeyCode::Up, NONE)],
        "↑",
        "Edit the last waiting message",
    )),
    on_empty(bind(
        Context::Composer,
        Bound::Help,
        &[(KeyCode::Char('?'), NONE)],
        "?",
        "Shortcuts",
    )),
    bind(
        Context::Composer,
        Bound::ExpandTasks,
        &[(KeyCode::Char('t'), CTRL)],
        "ctrl+t",
        "Show every task, or just the current one",
    ),
    bind(
        Context::Composer,
        Bound::CycleMode,
        &[(KeyCode::BackTab, SHIFT), (KeyCode::BackTab, NONE)],
        "shift+tab",
        "Cycle the permission mode: ask, accept edits, read-only",
    ),
    bind(
        Context::Composer,
        Bound::Editor,
        &[(KeyCode::Char('g'), CTRL)],
        "ctrl+g",
        "Edit the message in $EDITOR",
    ),
    bind(
        Context::Composer,
        Bound::PasteImage,
        &[(KeyCode::Char('v'), CTRL), (KeyCode::Char('v'), ALT)],
        "ctrl+v, alt+v",
        "Paste an image from the clipboard",
    ),
    bind(
        Context::Composer,
        Bound::SearchHistory,
        &[(KeyCode::Char('r'), CTRL)],
        "ctrl+r",
        "Search earlier messages",
    ),
    bind(
        Context::Composer,
        Bound::Expand,
        &[(KeyCode::Char('o'), CTRL)],
        "ctrl+o",
        "Show the whole transcript, expanded",
    ),
    bind(
        Context::Composer,
        Bound::PageUp,
        &[(KeyCode::PageUp, NONE)],
        "pgup",
        "Scroll the transcript up",
    ),
    bind(
        Context::Composer,
        Bound::PageDown,
        &[(KeyCode::PageDown, NONE)],
        "pgdn",
        "Scroll the transcript down",
    ),
    bind(
        Context::Popup,
        Bound::Up,
        &[(KeyCode::Up, NONE), (KeyCode::Char('p'), CTRL)],
        "up",
        "Previous match",
    ),
    bind(
        Context::Popup,
        Bound::Down,
        &[(KeyCode::Down, NONE), (KeyCode::Char('n'), CTRL)],
        "down",
        "Next match",
    ),
    bind(
        Context::Popup,
        Bound::Complete,
        &[(KeyCode::Tab, NONE)],
        "tab",
        "Complete",
    ),
    bind(
        Context::Popup,
        Bound::Pick,
        &[(KeyCode::Enter, NONE)],
        "enter",
        "Run the command or insert the file",
    ),
    bind(
        Context::Popup,
        Bound::Close,
        &[(KeyCode::Esc, NONE)],
        "esc",
        "Close the list",
    ),
    bind(
        Context::Menu,
        Bound::Up,
        &[(KeyCode::Up, NONE), (KeyCode::Char('p'), CTRL)],
        "↑",
        "Previous",
    ),
    bind(
        Context::Menu,
        Bound::Down,
        &[(KeyCode::Down, NONE), (KeyCode::Char('n'), CTRL)],
        "↓",
        "Next",
    ),
    bind(
        Context::Menu,
        Bound::Toggle,
        &[(KeyCode::Char(' '), NONE)],
        "space",
        "Pick or unpick, where several can be picked",
    ),
    bind(
        Context::Menu,
        Bound::Pick,
        &[(KeyCode::Enter, NONE)],
        "enter",
        "Choose",
    ),
    bind(
        Context::Menu,
        Bound::Close,
        &[(KeyCode::Esc, NONE)],
        "esc",
        "Close, or decline a prompt",
    ),
    bind(
        Context::Pager,
        Bound::Up,
        &[(KeyCode::Up, NONE), (KeyCode::Char('k'), NONE)],
        "↑",
        "Scroll up",
    ),
    bind(
        Context::Pager,
        Bound::Down,
        &[(KeyCode::Down, NONE), (KeyCode::Char('j'), NONE)],
        "↓",
        "Scroll down",
    ),
    bind(
        Context::Pager,
        Bound::PageUp,
        &[(KeyCode::PageUp, NONE)],
        "pgup",
        "Page up",
    ),
    bind(
        Context::Pager,
        Bound::PageDown,
        &[(KeyCode::PageDown, NONE), (KeyCode::Char(' '), NONE)],
        "pgdn",
        "Page down",
    ),
    bind(
        Context::Pager,
        Bound::Close,
        &[(KeyCode::Esc, NONE), (KeyCode::Char('q'), NONE)],
        "esc, q",
        "Close",
    ),
];

/// The bindings in force.
#[derive(Default)]
pub struct Keymap;

impl Keymap {
    /// What `key` means in `context`. `empty` says whether the composer is empty.
    pub fn lookup(&self, context: Context, key: KeyEvent, empty: bool) -> Option<Bound> {
        // A typed character already reflects Shift (`?` arrives as Shift+`?` on most
        // terminals), so it doesn't count as a modifier.
        let pressed = match key.code {
            KeyCode::Char(_) => key.modifiers - SHIFT,
            _ => key.modifiers,
        };

        BINDINGS
            .iter()
            .filter(|b| b.context == context && (empty || !b.when_empty))
            .find(|b| {
                b.keys
                    .iter()
                    .any(|&(code, modifiers)| key.code == code && pressed == modifiers)
            })
            .map(|b| b.bound)
    }

    /// Every binding by context, as `(context title, [(keys, description)])`.
    pub fn help(&self) -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
        [
            Context::Composer,
            Context::Popup,
            Context::Menu,
            Context::Pager,
        ]
        .into_iter()
        .map(|context| {
            let bindings = BINDINGS
                .iter()
                .filter(|b| b.context == context)
                .map(|b| (b.label, b.description))
                .collect();
            (context.title(), bindings)
        })
        .collect()
    }

    /// The label of the keys bound to `bound` in `context`, for hints.
    pub fn label(&self, context: Context, bound: Bound) -> &'static str {
        BINDINGS
            .iter()
            .find(|b| b.context == context && b.bound == bound)
            .map_or("", |b| b.label)
    }
}
