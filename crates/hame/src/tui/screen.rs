//! The rows around the transcript, drawn from the model: the activity line, the task list,
//! waiting messages and the footer.

use hame_proto::control::session::{InputMode, SessionState, Task, TaskStatus};
use ratatui::text::{Line, Span};

use super::keymap::{Bound, Context, Keymap};
use super::model::{Entry, Model};
use super::render::theme;
use super::transcript::call_line;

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
        let running = self.entries.values().rev().find_map(|entry| match entry {
            // A call left without a result by an earlier turn isn't running.
            Entry::Tool(call)
                if call.result.is_none() && Some(call.started_at) >= self.turn_started_at =>
            {
                Some(call_line(call))
            }
            _ => None,
        });
        let what = running.unwrap_or_else(|| "Working".into());
        let since = self.turn_started_at.map(|at| (now_ms - at).max(0) / 1000);
        let hint = match since {
            Some(secs) => format!(" ({secs}s · esc to interrupt)"),
            None => " (esc to interrupt)".into(),
        };

        vec![Line::from(vec![
            Span::styled(format!("{frame} "), theme::ACTIVE),
            Span::raw(what),
            Span::styled(hint, theme::DIM),
        ])]
    }

    /// The task list: every task, or collapsed to the current one and a count.
    pub fn task_lines(&self, expanded: bool) -> Vec<Line<'_>> {
        if self.tasks.iter().all(|t| t.status == TaskStatus::Completed) {
            return Vec::new();
        }
        let line = |task: &'_ Task| match task.status {
            TaskStatus::Completed => Line::styled(format!("  ☒ {}", task.subject), theme::DONE),
            TaskStatus::InProgress => Line::styled(
                format!(
                    "  ◼ {}",
                    task.active_form.as_deref().unwrap_or(&task.subject)
                ),
                theme::BOLD,
            ),
            TaskStatus::Pending => Line::raw(format!("  ◻ {}", task.subject)),
        };
        if expanded {
            return self.tasks.iter().map(line).collect();
        }

        let done = self
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Completed)
            .count();
        let current = self
            .tasks
            .iter()
            .find(|t| t.status == TaskStatus::InProgress)
            .or_else(|| self.tasks.iter().find(|t| t.status == TaskStatus::Pending));
        let mut lines: Vec<Line> = current.into_iter().map(line).collect();
        lines.push(Line::styled(
            format!("    {done} of {} tasks done", self.tasks.len()),
            theme::DIM,
        ));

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
        let (mode, style) = theme::mode(self.mode());
        spans.push(Span::styled(format!(" {mode} "), style));
        if let Some(model) = self.model_name() {
            let model = match self.reasoning() {
                Some(reasoning) => format!(" {model} ({reasoning}) "),
                None => format!(" {model} "),
            };
            spans.push(Span::styled(model, theme::DIM));
        }
        let place = match &self.node {
            Some(node) => format!(" {node}: {} ", self.dir()),
            None => format!(" {} ", self.dir()),
        };
        spans.push(Span::styled(place, theme::DIM));
        if let Some(used) = self.context_used() {
            spans.push(Span::styled(format!(" {used}% context "), theme::DIM));
        }
        match &self.error {
            Some(error) => spans.push(Span::styled(format!(" {error}"), theme::ERROR)),
            None if let Some(info) = &self.info => {
                spans.push(Span::styled(format!(" {info}"), theme::DIM));
            }
            None if !composing => {
                let help = keymap.label(Context::Composer, Bound::Help);
                spans.push(Span::styled(format!(" {help} shortcuts"), theme::DIM));
            }
            None => {}
        }

        Line::from(spans)
    }
}
