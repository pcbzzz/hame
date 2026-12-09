//! The rows around the transcript, drawn from the model: the activity line, the task list,
//! waiting messages and the footer.

use hame_proto::control::session::{InputMode, SessionState, TaskStatus};
use ratatui::text::{Line, Span};

use super::keymap::{Bound, Context, Keymap};
use super::model::Model;
use super::render::theme;

/// Most tasks shown; the rest are counted.
const TASK_LINES: usize = 8;

/// The spinner's frames, one per [`SPIN`].
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// How long each spinner frame shows.
pub const SPIN: std::time::Duration = std::time::Duration::from_millis(80);

impl Model {
    /// Whether anything on screen moves on its own, so frames are wanted without input.
    pub fn animating(&self) -> bool {
        self.state() == SessionState::Running || self.retrying.is_some()
    }

    /// While a turn runs: what it's doing, or the retry countdown.
    pub fn activity(&self, now_ms: i64) -> Vec<Line<'_>> {
        if let Some(retry) = &self.retrying {
            let secs = (retry.retry_at - now_ms).max(0) / 1000;
            return vec![Line::styled(
                format!(
                    "  Retrying in {secs}s ({}/{}): {}",
                    retry.attempt, retry.max_attempts, retry.message
                ),
                theme::WARNING,
            )];
        }
        if self.state() != SessionState::Running {
            return Vec::new();
        }
        let frame = SPINNER[(now_ms / SPIN.as_millis() as i64) as usize % SPINNER.len()];

        vec![Line::from(vec![
            Span::styled(format!("{frame} "), theme::ACTIVE),
            Span::raw("Working"),
            Span::styled(" (esc to interrupt)", theme::DIM),
        ])]
    }

    pub fn task_lines(&self) -> Vec<Line<'_>> {
        if self.tasks.iter().all(|t| t.status == TaskStatus::Completed) {
            return Vec::new();
        }
        let mut lines: Vec<Line> = self
            .tasks
            .iter()
            .take(TASK_LINES)
            .map(|task| match task.status {
                TaskStatus::Completed => Line::styled(format!("  ☒ {}", task.subject), theme::DONE),
                TaskStatus::InProgress => Line::styled(
                    format!(
                        "  ◼ {}",
                        task.active_form.as_deref().unwrap_or(&task.subject)
                    ),
                    theme::BOLD,
                ),
                TaskStatus::Pending => Line::raw(format!("  ◻ {}", task.subject)),
            })
            .collect();
        if self.tasks.len() > TASK_LINES {
            lines.push(Line::styled(
                format!("  … {} more", self.tasks.len() - TASK_LINES),
                theme::DIM,
            ));
        }

        lines
    }

    pub fn waiting_lines(&self) -> Vec<Line<'_>> {
        self.waiting_items()
            .map(|item| {
                let what = match item.mode {
                    InputMode::Queue => "queued",
                    InputMode::Steer => "steering",
                };
                let first = item.text.lines().next().unwrap_or_default();
                Line::styled(format!("  {what}: {first}"), theme::DIM)
            })
            .collect()
    }

    /// The model, the folder, the state, and a hint or the last failure.
    pub fn footer(&self, keymap: &Keymap, composing: bool) -> Line<'_> {
        let mut spans = Vec::new();
        let state = match self.state() {
            _ if !self.connected => Some(("reconnecting…", theme::WARNING)),
            SessionState::WaitingForApproval => Some(("waiting for approval", theme::WARNING)),
            SessionState::WaitingForAnswer => Some(("waiting for an answer", theme::WARNING)),
            SessionState::Error => Some(("failed; send a message to go on", theme::ERROR)),
            SessionState::Idle | SessionState::Running => None,
        };
        if let Some((state, style)) = state {
            spans.push(Span::styled(format!(" {state} "), style));
        }
        let model = self
            .session
            .as_ref()
            .and_then(|s| s.model.as_deref())
            .or(self.model.as_deref());
        if let Some(model) = model {
            spans.push(Span::styled(format!(" {model} "), theme::DIM));
        }
        spans.push(Span::styled(format!(" {} ", self.dir()), theme::DIM));
        match &self.error {
            Some(error) => spans.push(Span::styled(format!(" {error}"), theme::ERROR)),
            None if !composing => {
                let help = keymap.label(Context::Composer, Bound::Help);
                spans.push(Span::styled(format!(" {help} shortcuts"), theme::DIM));
            }
            None => {}
        }

        Line::from(spans)
    }
}
