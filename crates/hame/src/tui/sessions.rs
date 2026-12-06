//! The sessions screen: every session, newest first, to open, start or archive.

use hame_proto::control::session::{SessionInfo, SessionState};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};

/// What a key on the sessions screen asks for.
#[derive(Debug, PartialEq)]
pub enum SessionsAction {
    Open(SessionInfo),
    /// Start a session in the current folder.
    New,
    /// Trust the current folder as a project, then start a session in it.
    Trust,
    Archive(SessionInfo),
    Quit,
}

#[derive(Debug, Default)]
pub struct Sessions {
    sessions: Vec<SessionInfo>,
    selected: ListState,
    /// The daemon refused to start a session here because the folder isn't trusted.
    pub untrusted: Option<String>,
    pub error: Option<String>,
}

impl Sessions {
    pub fn set(&mut self, sessions: Vec<SessionInfo>) {
        let selected = self
            .selected
            .selected()
            .and_then(|i| self.sessions.get(i))
            .map(|s| s.id);
        self.sessions = sessions;
        let index = selected
            .and_then(|id| self.sessions.iter().position(|s| s.id == id))
            .or((!self.sessions.is_empty()).then_some(0));
        self.selected.select(index);
        self.error = None;
    }

    pub fn key(&mut self, key: KeyEvent) -> Option<SessionsAction> {
        self.error = None;
        if self.untrusted.take().is_some() {
            return (key.code == KeyCode::Char('y')).then_some(SessionsAction::Trust);
        }
        let selected = || {
            self.selected
                .selected()
                .and_then(|i| self.sessions.get(i))
                .cloned()
        };

        match key.code {
            KeyCode::Up => self.selected.select_previous(),
            KeyCode::Down => self.selected.select_next(),
            KeyCode::Enter => return selected().map(SessionsAction::Open),
            KeyCode::Char('a') => return selected().map(SessionsAction::Archive),
            KeyCode::Char('n') => return Some(SessionsAction::New),
            KeyCode::Char('q') | KeyCode::Esc => return Some(SessionsAction::Quit),
            _ => {}
        }

        None
    }

    pub fn render(&mut self, frame: &mut Frame, now_ms: i64) {
        let [title, list, status] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        frame.render_widget(Line::from(" hame · sessions").bold(), title);

        let items: Vec<ListItem> = self
            .sessions
            .iter()
            .map(|session| {
                let (mark, color) = match session.state {
                    SessionState::Idle => ("○", Color::DarkGray),
                    SessionState::Running => ("●", Color::Blue),
                    SessionState::WaitingForApproval | SessionState::WaitingForAnswer => {
                        ("◆", Color::Yellow)
                    }
                    SessionState::Error => ("✗", Color::Red),
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!(" {mark} "), Style::new().fg(color)),
                    Span::raw(session.title.as_deref().unwrap_or("untitled")),
                    Span::raw(format!(
                        "  {}  {}",
                        session.working_dir,
                        age(now_ms - session.created_at)
                    ))
                    .dim(),
                ]))
            })
            .collect();
        let list_widget = List::new(items).highlight_style(Style::new().reversed());
        match self.sessions.is_empty() {
            true => frame.render_widget(
                Paragraph::new("  No sessions yet. Press n to start one in this folder.").dim(),
                list,
            ),
            false => frame.render_stateful_widget(list_widget, list, &mut self.selected),
        }

        let line = match (&self.untrusted, &self.error) {
            (Some(message), _) => Line::styled(
                format!(" Trust this folder as a project? y/n  ({message})"),
                Style::new().fg(Color::Yellow),
            ),
            (_, Some(error)) => Line::styled(format!(" {error}"), Style::new().fg(Color::Red)),
            _ => Line::from(" enter open · n new here · a archive · q quit").dim(),
        };
        frame.render_widget(line, status);
    }
}

/// How long ago, in the largest whole unit.
fn age(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    match secs {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}
