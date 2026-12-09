//! The transcript pane: the session's entries and what's streaming, scrolled from the
//! bottom.

use std::cell::Cell;

use hame_proto::control::session::LiveKind;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Widget, Wrap};

use super::model::{Entry, Model};
use super::render::{Renderable, theme};

/// Most lines of a tool result shown.
const RESULT_LINES: usize = 3;

/// Where the reader is in the transcript.
pub struct Transcript {
    /// Rows scrolled up from the bottom; 0 follows new output.
    scroll: usize,
    /// As of the last render: the page height, the most `scroll` can be, and whether the
    /// top is shown.
    page: Cell<usize>,
    bottom: Cell<usize>,
    at_top: Cell<bool>,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            scroll: 0,
            page: Cell::new(10),
            bottom: Cell::new(usize::MAX),
            at_top: Cell::new(false),
        }
    }
}

impl Transcript {
    /// Scrolls by `pages`, up for negative.
    pub fn scroll(&mut self, pages: isize) {
        let rows = self.page.get().saturating_mul(pages.unsigned_abs());
        self.scroll = match pages < 0 {
            true => self.scroll.saturating_add(rows).min(self.bottom.get()),
            false => self.scroll.saturating_sub(rows),
        };
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll = 0;
    }

    /// Whether the oldest loaded entry is on screen, so the page before it is wanted.
    pub fn at_top(&self) -> bool {
        self.at_top.get()
    }

    pub fn view<'a>(&'a self, model: &'a Model) -> TranscriptView<'a> {
        TranscriptView {
            transcript: self,
            model,
        }
    }
}

pub struct TranscriptView<'a> {
    transcript: &'a Transcript,
    model: &'a Model,
}

impl TranscriptView<'_> {
    fn lines(&self) -> Vec<Line<'_>> {
        let mut lines: Vec<Line> = Vec::new();
        if self.model.more {
            lines.push(Line::styled("  ↑ PageUp for earlier messages", theme::DIM));
        }
        lines.extend(self.model.entries.values().flat_map(entry_lines));
        for block in self.model.live.values() {
            let style = match block.kind {
                LiveKind::Text => Default::default(),
                LiveKind::Reasoning => theme::REASONING,
                LiveKind::ToolInput => theme::TOOL,
            };
            if let Some(tool) = &block.tool {
                lines.push(Line::styled(format!("● {}…", tool.name), style));
                continue;
            }
            lines.extend(block.text.lines().map(|l| Line::styled(l, style)));
        }

        lines
    }
}

impl Renderable for TranscriptView<'_> {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        let paragraph = Paragraph::new(Text::from(self.lines())).wrap(Wrap { trim: false });
        let total = paragraph.line_count(area.width);
        let height = area.height as usize;
        let bottom = total.saturating_sub(height);
        let scroll = self.transcript.scroll.min(bottom);

        self.transcript.page.set(height.saturating_sub(2).max(1));
        self.transcript.bottom.set(bottom);
        self.transcript.at_top.set(scroll == bottom);
        paragraph
            .scroll(((bottom - scroll) as u16, 0))
            .render(area, buf);
    }

    fn height(&self, _width: u16) -> u16 {
        0
    }
}

fn entry_lines(entry: &Entry) -> Vec<Line<'_>> {
    let mut lines = match entry {
        Entry::User(text) => prefixed(text, "› ", theme::USER),
        Entry::Notice(text) => prefixed(text, "· ", theme::DIM),
        Entry::Assistant(text) => text.lines().map(Line::raw).collect(),
        Entry::Reasoning(text) => prefixed(text, "∴ ", theme::REASONING),
        Entry::Call { name, summary } => vec![Line::from(vec![
            Span::styled("● ", theme::TOOL),
            Span::styled(name.as_str(), theme::BOLD),
            Span::raw(format!("({summary})")),
        ])],
        Entry::Result { text, is_error } => {
            let style = if *is_error { theme::ERROR } else { theme::DIM };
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
                    format!("    … +{} lines", all.len() - RESULT_LINES),
                    theme::DIM,
                ));
            }
            lines
        }
        Entry::Failed(message) => prefixed(message, "✗ ", theme::ERROR),
    };
    lines.push(Line::raw(""));

    lines
}

/// `text`'s lines, the first after `lead` and the rest indented to match.
fn prefixed<'a>(text: &'a str, lead: &'static str, style: ratatui::style::Style) -> Vec<Line<'a>> {
    text.lines()
        .enumerate()
        .map(|(i, line)| {
            let lead = if i == 0 { lead } else { "  " };
            Line::styled(format!("{lead}{line}"), style)
        })
        .collect()
}
