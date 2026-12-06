//! Drawing the chat screen.

use hame_proto::control::session::{InputMode, LiveKind, SessionState, TaskStatus};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};

use super::{Chat, Entry, Prompt};

/// Most lines of a tool result shown.
const RESULT_LINES: usize = 3;
/// Most tasks shown; the rest are counted.
const TASK_LINES: usize = 8;

impl Entry {
    fn lines(&self) -> Vec<Line<'_>> {
        let mut lines = match self {
            Entry::User(text) => prefixed(text, "> ", Style::new().fg(Color::Cyan).bold()),
            Entry::Notice(text) => prefixed(text, "· ", Style::new().dim()),
            Entry::Assistant(text) => text.lines().map(Line::raw).collect(),
            Entry::Reasoning(text) => prefixed(text, "∴ ", Style::new().dim().italic()),
            Entry::Call { name, summary } => vec![Line::from(vec![
                Span::styled("● ", Style::new().fg(Color::Yellow)),
                Span::styled(name.as_str(), Style::new().bold()),
                Span::raw(format!("({summary})")),
            ])],
            Entry::Result { text, is_error } => {
                let style = match is_error {
                    true => Style::new().fg(Color::Red),
                    false => Style::new().dim(),
                };
                let all: Vec<&str> = text.lines().collect();
                let mut lines: Vec<Line> = all
                    .iter()
                    .take(RESULT_LINES)
                    .enumerate()
                    .map(|(i, line)| {
                        let lead = if i == 0 { "  ⎿ " } else { "    " };
                        Line::styled(format!("{lead}{line}"), style)
                    })
                    .collect();
                if all.len() > RESULT_LINES {
                    lines.push(Line::styled(
                        format!("    … {} more lines", all.len() - RESULT_LINES),
                        Style::new().dim(),
                    ));
                }
                lines
            }
            Entry::Failed(message) => prefixed(message, "✗ ", Style::new().fg(Color::Red)),
        };
        lines.push(Line::raw(""));

        lines
    }
}

/// `text`'s lines, the first after `lead` and the rest indented to match.
fn prefixed<'a>(text: &'a str, lead: &'static str, style: Style) -> Vec<Line<'a>> {
    text.lines()
        .enumerate()
        .map(|(i, line)| {
            let lead = if i == 0 { lead } else { "  " };
            Line::styled(format!("{lead}{line}"), style)
        })
        .collect()
}

impl Chat {
    pub fn render(&mut self, frame: &mut Frame, now_ms: i64) {
        let prompt = Paragraph::new(self.prompt_lines()).wrap(Wrap { trim: false });
        let prompt_height = prompt.line_count(frame.area().width) as u16;
        let waiting: Vec<Line> = self
            .waiting_items()
            .map(|(mode, text)| {
                let what = match mode {
                    InputMode::Queue => "queued",
                    InputMode::Steer => "steering",
                };
                Line::styled(
                    format!("  {what}: {}", text.lines().next().unwrap_or_default()),
                    Style::new().dim(),
                )
            })
            .collect();
        let tasks = self.task_lines();
        let input_height = match self.prompt {
            Some(_) => 0,
            None => self.input.lines() + 2,
        };
        let [
            transcript,
            waiting_area,
            tasks_area,
            prompt_area,
            status,
            input,
        ] = Layout::vertical([
            Constraint::Min(3),
            Constraint::Length(waiting.len() as u16),
            Constraint::Length(tasks.len() as u16),
            Constraint::Length(prompt_height),
            Constraint::Length(1),
            Constraint::Length(input_height),
        ])
        .areas(frame.area());

        let (scroll, page, at_top) = self.render_transcript(frame, transcript);
        frame.render_widget(Paragraph::new(waiting), waiting_area);
        frame.render_widget(Paragraph::new(tasks), tasks_area);
        frame.render_widget(prompt, prompt_area);
        frame.render_widget(self.status_line(now_ms), status);
        if self.prompt.is_none() {
            let title = self.session.title.as_deref().unwrap_or("untitled");
            self.input.render(
                frame,
                input,
                Block::new()
                    .borders(Borders::TOP | Borders::BOTTOM)
                    .title(Line::from(format!(" {title} ")).dim()),
            );
        }
        (self.scroll, self.page, self.at_top) = (scroll, page, at_top);
    }

    /// Draws the transcript scrolled `self.scroll` lines up from the bottom, returning that
    /// scroll clamped to the text, the page height and whether the top is shown.
    fn render_transcript(&self, frame: &mut Frame, area: Rect) -> (usize, usize, bool) {
        let mut lines: Vec<Line> = Vec::new();
        if self.more {
            lines.push(Line::styled(
                "  ↑ PageUp for earlier messages",
                Style::new().dim(),
            ));
        }
        lines.extend(self.entries.values().flat_map(Entry::lines));
        for block in self.live.values() {
            let style = match block.kind {
                LiveKind::Text => Style::new(),
                LiveKind::Reasoning => Style::new().dim().italic(),
                LiveKind::ToolInput => Style::new().fg(Color::Yellow).dim(),
            };
            if let Some(tool) = &block.tool {
                lines.push(Line::styled(format!("● {}…", tool.name), style));
                continue;
            }
            lines.extend(block.text.lines().map(|l| Line::styled(l, style)));
        }

        let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
        let total = paragraph.line_count(area.width);
        let height = area.height as usize;
        let bottom = total.saturating_sub(height);
        let scroll = self.scroll.min(bottom);
        frame.render_widget(paragraph.scroll(((bottom - scroll) as u16, 0)), area);

        (
            scroll,
            height.saturating_sub(2).max(1),
            scroll == bottom && self.more,
        )
    }

    fn task_lines(&self) -> Vec<Line<'_>> {
        if self.tasks.is_empty() || self.tasks.iter().all(|t| t.status == TaskStatus::Completed) {
            return Vec::new();
        }
        let mut lines: Vec<Line> = self
            .tasks
            .iter()
            .take(TASK_LINES)
            .map(|task| match task.status {
                TaskStatus::Completed => Line::styled(
                    format!("  ☒ {}", task.subject),
                    Style::new().dim().crossed_out(),
                ),
                TaskStatus::InProgress => Line::styled(
                    format!(
                        "  ◼ {}",
                        task.active_form.as_deref().unwrap_or(&task.subject)
                    ),
                    Style::new().bold(),
                ),
                TaskStatus::Pending => Line::raw(format!("  ◻ {}", task.subject)),
            })
            .collect();
        if self.tasks.len() > TASK_LINES {
            lines.push(Line::styled(
                format!("  … {} more", self.tasks.len() - TASK_LINES),
                Style::new().dim(),
            ));
        }

        lines
    }

    fn prompt_lines(&self) -> Vec<Line<'_>> {
        match &self.prompt {
            None => Vec::new(),
            Some(Prompt::Question(form)) => form.lines(),
            Some(Prompt::Permission {
                tool,
                detail,
                reason,
                suggestions,
                ..
            }) => {
                let mut lines = vec![Line::from(vec![
                    Span::styled(" Allow ", Style::new().reversed().fg(Color::Yellow)),
                    Span::styled(format!(" {tool}"), Style::new().bold()),
                ])];
                lines.extend(detail.lines().map(|l| Line::raw(format!("  {l}"))));
                lines.push(Line::styled(format!("  {reason}"), Style::new().dim()));
                let mut keys = vec!["y allow"];
                let remember;
                if !suggestions.is_empty() {
                    remember = format!("a allow and remember {}", suggestions.join(", "));
                    keys.push(&remember);
                }
                keys.extend(["n decline", "esc sessions"]);
                lines.push(Line::styled(keys.join(" · "), Style::new().dim()));
                lines
            }
        }
    }

    fn status_line(&self, now_ms: i64) -> Line<'_> {
        let (state, color) = match self.session.state {
            _ if !self.connected => ("reconnecting…", Color::Yellow),
            SessionState::Idle => ("ready", Color::Green),
            SessionState::Running => ("working… (esc to interrupt)", Color::Blue),
            SessionState::WaitingForApproval => ("waiting for approval", Color::Yellow),
            SessionState::WaitingForAnswer => ("waiting for an answer", Color::Yellow),
            SessionState::Error => ("failed; send a message to go on", Color::Red),
        };
        let mut spans = vec![Span::styled(
            format!(" {state}"),
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        )];
        if let Some(model) = &self.model {
            spans.push(Span::raw(format!("  {model}")).dim());
        }
        if let Some(retry) = &self.retrying {
            let secs = (retry.retry_at - now_ms).max(0) / 1000;
            spans.push(Span::styled(
                format!(
                    "  retrying in {secs}s ({}/{}): {}",
                    retry.attempt, retry.max_attempts, retry.message
                ),
                Style::new().fg(Color::Yellow),
            ));
        }
        if let Some(error) = &self.error {
            spans.push(Span::styled(
                format!("  {error}"),
                Style::new().fg(Color::Red),
            ));
        }
        if self.prompt.is_none() {
            spans.push(
                Span::raw("  enter queue · tab steer · ctrl+g send now · ↑ edit waiting").dim(),
            );
        }

        Line::from(spans)
    }
}
